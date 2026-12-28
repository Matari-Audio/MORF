//! Compact top-bar preset switcher (`[<] [Name *] [>] [Save]`) with an anchored category
//! dropdown menu and inline rename / save-as entry.

use morf::prelude::{Align, El, Id, Key, Ui, stack};
use morf_kit::behavior::{consume_escape, unconsumed_escape};
use morf_kit::{Face, Tokens, Tone, Type, container, dot, label};
use morf_kit_controls::{S2Icon, Variant, button, s2_glyph};
use morf_kit_entry::{EntryOpts, EntryState, entry};
use morf_kit_overlay::{MenuItem, action_menu, item, separator, submenu};

/// Maximum character length accepted by the inline preset name entry.
const MAX_NAME_LEN: usize = 64;

/// One preset row displayed in [`preset_bar`]'s dropdown menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresetBarItem<'a> {
    pub name: &'a str,
    pub category: &'a str,
    pub user: bool,
}

/// Which inline naming prompt is active inside [`PresetBarState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresetNaming {
    New,
    Rename,
}

/// Action emitted by [`preset_bar`] on the frame a user interacts with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetBarAction {
    Load(usize),
    Save,
    SaveAs(String),
    Rename(String),
    Delete,
    OpenFolder,
    Opened,
}

/// Ephemeral UI state for [`preset_bar`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetBarState {
    pub open: bool,
    pub naming: Option<(PresetNaming, String)>,
}

#[derive(Default)]
struct LastBarInput(Option<Id>);

#[derive(Default)]
struct NamingInitialized(bool);

impl PresetBarState {
    /// Creates a closed, idle [`PresetBarState`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            open: false,
            naming: None,
        }
    }

    /// Closes any open dropdown menu and cancels any active inline naming prompt.
    pub fn close(&mut self) {
        self.open = false;
        self.naming = None;
    }

    /// Enters inline naming mode (`kind`) pre-populated with `initial`, scheduling focus and
    /// full-text selection on the next frame the inline entry is rendered.
    pub fn begin_naming(&mut self, ui: &mut Ui, kind: PresetNaming, initial: impl Into<String>) {
        self.open = false;
        self.naming = Some((kind, initial.into()));
        if let Some(input_id) = ui.local::<LastBarInput>(Id::default()).0 {
            ui.local::<NamingInitialized>(input_id).0 = false;
        }
    }

    /// Whether the dropdown menu is open or an inline naming prompt is active.
    #[must_use]
    pub const fn busy(&self) -> bool {
        self.open || self.naming.is_some()
    }

    /// Whether [`preset_bar`] should claim `key` instead of letting it pass through to the host.
    #[must_use]
    pub const fn claims_key(&self, key: Key) -> bool {
        if self.naming.is_some() {
            return true;
        }
        if self.open {
            return matches!(
                key,
                Key::Escape
                    | Key::Enter
                    | Key::Space
                    | Key::Up
                    | Key::Down
                    | Key::Left
                    | Key::Right
                    | Key::Home
                    | Key::End
                    | Key::Tab
            );
        }
        false
    }
}

/// Configuration and read-only view data for [`preset_bar`].
#[derive(Debug, Clone, Copy)]
pub struct PresetBarSpec<'a> {
    pub id: &'a str,
    pub items: &'a [PresetBarItem<'a>],
    pub active: usize,
    pub dirty: bool,
    pub error: Option<&'a str>,
    pub width: f32,
    pub has_folder: bool,
    pub can_save: bool,
    pub can_modify: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MenuCmd {
    Load(usize),
    BeginNaming(PresetNaming),
    Delete,
    OpenFolder,
}

fn grouped_rows(items: &[PresetBarItem<'_>], active: usize, user: bool) -> Vec<MenuItem<MenuCmd>> {
    let filtered: Vec<(usize, &PresetBarItem<'_>)> = items
        .iter()
        .enumerate()
        .filter(|(_, p)| p.user == user)
        .collect();
    let make_row = |&(idx, p): &(usize, &PresetBarItem<'_>)| {
        item(p.name, MenuCmd::Load(idx)).toggle(idx == active)
    };
    let mut rows = Vec::new();
    for group in filtered.chunk_by(|a, b| a.1.category == b.1.category) {
        let cat = group[0].1.category;
        if cat.is_empty() {
            rows.extend(group.iter().map(make_row));
        } else {
            rows.push(submenu(cat, group.iter().map(make_row)));
        }
    }
    rows
}

fn build_menu_rows(spec: &PresetBarSpec<'_>, active: usize) -> Vec<MenuItem<MenuCmd>> {
    let mut rows = grouped_rows(spec.items, active, false);
    let user_rows = grouped_rows(spec.items, active, true);
    if !user_rows.is_empty() {
        if !rows.is_empty() {
            rows.push(separator());
        }
        rows.extend(user_rows);
    }

    let mut actions = Vec::new();
    if spec.can_save {
        actions.push(item(
            "Save as\u{2026}",
            MenuCmd::BeginNaming(PresetNaming::New),
        ));
    }
    if spec.can_modify {
        actions.push(item(
            "Rename\u{2026}",
            MenuCmd::BeginNaming(PresetNaming::Rename),
        ));
        actions.push(submenu(
            "Delete",
            [item("Delete this preset", MenuCmd::Delete)],
        ));
    }
    if spec.has_folder {
        actions.push(item("Open folder", MenuCmd::OpenFolder));
    }
    if !actions.is_empty() {
        if !rows.is_empty() {
            rows.push(separator());
        }
        rows.extend(actions);
    }
    rows
}

/// Renders a compact top-bar preset switcher (`[<] [Name *] [>] [Save]`) with an anchored
/// dropdown menu and inline Save-As / Rename entry.
#[must_use]
pub fn preset_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBarState,
    spec: PresetBarSpec<'_>,
) -> (El, Option<PresetBarAction>) {
    morf_kit::behavior::prune_orphans(ui);
    let base = Id::of(spec.id);
    let prev_id = base.join("prev");
    let name_id = base.join("name");
    let next_id = base.join("next");
    let save_id = base.join("save");
    let cancel_id = base.join("cancel");
    let input_id = base.join("input");

    ui.local::<LastBarInput>(Id::default()).0 = Some(input_id);

    let len = spec.items.len();
    let active = spec.active.min(len.saturating_sub(1));
    let current_name = spec.items.get(active).map_or("", |p| p.name);
    let field_w = spec.width.max(t.size.control);

    let icon_btn = |ui: &mut Ui, id: Id, icon: S2Icon, tip: &str, tone: Tone| -> (El, bool) {
        let b = button(ui, t, id, tip)
            .variant(Variant::Soft)
            .tone(tone)
            .picture(t.size.control, |t, ink| s2_glyph(t, icon, ink, t.size.icon));
        let clicked = b.clicked();
        (b.el().tip(tip), clicked)
    };

    if let Some((kind, mut typed)) = state.naming.take() {
        state.open = false;
        if !ui.local::<NamingInitialized>(input_id).0 {
            ui.local::<NamingInitialized>(input_id).0 = true;
            ui.local::<EntryState>(input_id).reset_selected(typed.len());
            ui.focus(input_id);
        }

        let opts = EntryOpts {
            max_len: Some(MAX_NAME_LEN),
            placeholder: match kind {
                PresetNaming::New => "Preset name\u{2026}".into(),
                PresetNaming::Rename => "New name\u{2026}".into(),
            },
            ..EntryOpts::default()
        };
        let r = entry(ui, t, input_id.as_str(), &mut typed, &opts);
        let (save_el, save_clicked) =
            icon_btn(ui, save_id, S2Icon::Check, "Save preset name", Tone::Accent);
        let (cancel_el, cancel_clicked) =
            icon_btn(ui, cancel_id, S2Icon::Close, "Cancel", Tone::Ink);

        let escape = unconsumed_escape(ui);
        let outside =
            ui.clicked_outside(&[input_id.as_str(), save_id.as_str(), cancel_id.as_str()]);
        let mut action = None;

        if r.submitted || save_clicked {
            ui.local::<NamingInitialized>(input_id).0 = false;
            let trimmed = typed.trim().to_owned();
            if !trimmed.is_empty() {
                action = Some(match kind {
                    PresetNaming::New => PresetBarAction::SaveAs(trimmed),
                    PresetNaming::Rename => PresetBarAction::Rename(trimmed),
                });
            }
        } else if cancel_clicked || escape || outside {
            ui.local::<NamingInitialized>(input_id).0 = false;
            if escape {
                consume_escape(ui);
            }
        } else {
            state.naming = Some((kind, typed));
        }

        let bar = container::cells(t, [r.el.w(field_w).fixed(), save_el, cancel_el]);
        return (bar, action);
    }

    ui.local::<NamingInitialized>(input_id).0 = false;

    let mut action = None;
    let (prev_el, prev_clicked) = icon_btn(
        ui,
        prev_id,
        S2Icon::ChevronLeft,
        "Previous preset",
        Tone::Ink,
    );
    let (next_el, next_clicked) =
        icon_btn(ui, next_id, S2Icon::ChevronRight, "Next preset", Tone::Ink);
    if prev_clicked && len > 0 {
        action = Some(PresetBarAction::Load((active + len - 1) % len));
    } else if next_clicked && len > 0 {
        action = Some(PresetBarAction::Load((active + 1) % len));
    }

    let display_name = if current_name.is_empty() {
        "\u{2014}"
    } else {
        current_name
    };
    let mut name_btn = button(ui, t, name_id, "Presets").variant(Variant::Soft);
    name_btn = match spec.error {
        Some(err) => name_btn.label(err).tone(Tone::Danger),
        None if spec.dirty => {
            let content = container::cells(
                t,
                [
                    label(t, display_name)
                        .ty(Type::Label)
                        .face(Face::Body)
                        .tone(Tone::Ink)
                        .el()
                        .lines(1)
                        .clip()
                        .min_w(0.0)
                        .flex(1.0),
                    dot(t, Tone::Accent).fixed(),
                ],
            )
            .align(Align::Center);
            name_btn.content(content).tone(Tone::Ink)
        }
        None => name_btn.label(display_name).tone(Tone::Ink),
    };
    if name_btn.clicked() {
        state.open = !state.open;
        if state.open && action.is_none() {
            action = Some(PresetBarAction::Opened);
        }
    }
    let name_el = name_btn
        .el()
        .tip("Presets. An accent dot indicates unsaved changes");

    let (menu_el, picked) = if state.open {
        let rows = build_menu_rows(&spec, active);
        if rows.is_empty() {
            state.open = false;
            (El::empty(), None)
        } else {
            action_menu(ui, t, name_id, &mut state.open, rows)
        }
    } else {
        (El::empty(), None)
    };

    if let Some(cmd) = picked {
        match cmd {
            MenuCmd::Load(idx) => action = Some(PresetBarAction::Load(idx)),
            MenuCmd::BeginNaming(kind) => {
                let initial = match kind {
                    PresetNaming::Rename => current_name.to_owned(),
                    PresetNaming::New if active > 0 => current_name.to_owned(),
                    PresetNaming::New => String::new(),
                };
                state.begin_naming(ui, kind, initial);
            }
            MenuCmd::Delete => action = Some(PresetBarAction::Delete),
            MenuCmd::OpenFolder => action = Some(PresetBarAction::OpenFolder),
        }
    }

    let middle = stack([name_el.w(field_w), menu_el]).fixed();
    let mut cells = vec![prev_el, middle, next_el];

    if spec.can_save {
        let save_tip = if spec.can_modify {
            "Save changes to this preset"
        } else {
            "Save as a new preset"
        };
        let save_tone = if spec.dirty { Tone::Accent } else { Tone::Ink };
        let (save_el, save_clicked) = icon_btn(ui, save_id, S2Icon::Save, save_tip, save_tone);
        if save_clicked && action.is_none() {
            action = Some(PresetBarAction::Save);
        }
        cells.push(save_el);
    }

    (container::cells(t, cells), action)
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Input;
    use morf_kit::testing::{Bench, centre};
    use morf_kit_overlay::row_id;

    fn sample_items() -> Vec<PresetBarItem<'static>> {
        vec![
            PresetBarItem {
                name: "Init",
                category: "",
                user: false,
            },
            PresetBarItem {
                name: "Warm Pad",
                category: "Pads",
                user: false,
            },
            PresetBarItem {
                name: "Sub Bass",
                category: "Bass",
                user: false,
            },
            PresetBarItem {
                name: "My Lead",
                category: "",
                user: true,
            },
        ]
    }

    fn make_spec<'a>(items: &'a [PresetBarItem<'a>], active: usize) -> PresetBarSpec<'a> {
        let is_user = items.get(active).is_some_and(|p| p.user);
        PresetBarSpec {
            id: "pb",
            items,
            active,
            dirty: false,
            error: None,
            width: 160.0,
            has_folder: true,
            can_save: true,
            can_modify: is_user,
        }
    }

    #[test]
    fn prev_and_next_step_and_wrap() {
        let t = Tokens::studio();
        let items = sample_items();
        let mut state = PresetBarState::new();
        let mut active = 0usize;
        let mut last = None;
        let mut bench = Bench::new((400.0, 120.0));

        let step = |ui: &mut Ui,
                    state: &mut PresetBarState,
                    active: &mut usize,
                    out: &mut Option<PresetBarAction>| {
            let (el, act) = preset_bar(ui, &t, state, make_spec(&items, *active));
            *out = act.clone();
            if let Some(PresetBarAction::Load(next)) = act {
                *active = next;
            }
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert!(!state.busy());
        assert!(!state.claims_key(Key::Enter));

        // Prev from 0 wraps to last (3).
        let prev_pos = centre(bench.rect("pb::prev"));
        bench.click(prev_pos, &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert_eq!(last, Some(PresetBarAction::Load(3)));
        assert_eq!(active, 3);

        // Next from 3 wraps back to 0.
        let next_pos = centre(bench.rect("pb::next"));
        bench.click(next_pos, &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert_eq!(last, Some(PresetBarAction::Load(0)));
        assert_eq!(active, 0);

        // Next from 0 steps to 1.
        bench.click(next_pos, &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert_eq!(last, Some(PresetBarAction::Load(1)));
        assert_eq!(active, 1);
    }

    #[test]
    fn dropdown_opens_and_selects_preset_row() {
        let t = Tokens::studio();
        let items = sample_items();
        let mut state = PresetBarState::new();
        let mut active = 1usize;
        let mut last = None;
        let mut bench = Bench::new((480.0, 320.0));

        let step = |ui: &mut Ui,
                    state: &mut PresetBarState,
                    active: &mut usize,
                    out: &mut Option<PresetBarAction>| {
            let (el, act) = preset_bar(ui, &t, state, make_spec(&items, *active));
            *out = act.clone();
            if let Some(PresetBarAction::Load(next)) = act {
                *active = next;
            }
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });

        let trig_pos = centre(bench.rect("pb::name"));
        bench.click(trig_pos, &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert_eq!(last, Some(PresetBarAction::Opened));
        assert!(state.open);
        assert!(state.busy());
        assert!(state.claims_key(Key::Down));
        assert!(state.claims_key(Key::Escape));

        // Row 0 in the menu is "Init" (index 0).
        let init_row = row_id(Id::of("pb::name"), 0);
        let init_pos = centre(bench.rect(init_row.as_str()));
        bench.click(init_pos, &mut |ui| {
            step(ui, &mut state, &mut active, &mut last)
        });
        assert_eq!(last, Some(PresetBarAction::Load(0)));
        assert_eq!(active, 0);
        assert!(!state.open);
    }

    #[test]
    fn inline_save_as_submits_on_enter_and_cancels_on_escape() {
        let t = Tokens::studio();
        let items = sample_items();
        let mut state = PresetBarState::new();
        let mut last = None;
        let mut bench = Bench::new((480.0, 320.0));

        let step = |ui: &mut Ui, state: &mut PresetBarState, out: &mut Option<PresetBarAction>| {
            let (el, act) = preset_bar(ui, &t, state, make_spec(&items, 0));
            *out = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| step(ui, &mut state, &mut last));

        // Open dropdown and click "Save as…":
        // Rows: 0=Init, 1=Pads(submenu), 2=Bass(submenu), 3=sep, 4=My Lead, 5=sep, 6=Save as…
        let trig_pos = centre(bench.rect("pb::name"));
        bench.click(trig_pos, &mut |ui| step(ui, &mut state, &mut last));
        assert!(state.open);

        let save_as_row = row_id(Id::of("pb::name"), 6);
        let save_as_pos = centre(bench.rect(save_as_row.as_str()));
        bench.click(save_as_pos, &mut |ui| step(ui, &mut state, &mut last));
        assert!(!state.open);
        assert_eq!(state.naming, Some((PresetNaming::New, String::new())));
        assert!(state.busy());
        assert!(state.claims_key(Key::Char('a')));

        // Type a name and press Enter to submit SaveAs.
        bench.frame(
            Input {
                text: "Glass Bell".into(),
                ..Input::default()
            },
            &mut |ui| step(ui, &mut state, &mut last),
        );
        bench.key(Key::Enter, &mut |ui| step(ui, &mut state, &mut last));
        assert_eq!(last, Some(PresetBarAction::SaveAs("Glass Bell".into())));
        assert!(state.naming.is_none());
        assert!(!state.busy());

        // Enter Rename naming via begin_naming and cancel with Escape.
        state.begin_naming(&mut bench.ui, PresetNaming::Rename, "Old Name");
        bench.frame(Input::default(), &mut |ui| step(ui, &mut state, &mut last));
        assert!(state.naming.is_some());
        bench.key(Key::Escape, &mut |ui| step(ui, &mut state, &mut last));
        assert_eq!(last, None);
        assert!(state.naming.is_none());
        assert!(!state.busy());
    }

    #[test]
    fn empty_list_is_safe_for_rendering_and_stepping() {
        let t = Tokens::studio();
        let items: Vec<PresetBarItem<'static>> = Vec::new();
        let mut state = PresetBarState::new();
        let mut last = None;
        let mut bench = Bench::new((400.0, 120.0));

        let step = |ui: &mut Ui, state: &mut PresetBarState, out: &mut Option<PresetBarAction>| {
            let spec = PresetBarSpec {
                id: "empty",
                items: &items,
                active: 0,
                dirty: false,
                error: None,
                width: 140.0,
                has_folder: false,
                can_save: false,
                can_modify: false,
            };
            let (el, act) = preset_bar(ui, &t, state, spec);
            *out = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| step(ui, &mut state, &mut last));
        assert_eq!(last, None);

        for id in ["empty::prev", "empty::next", "empty::name"] {
            let pos = centre(bench.rect(id));
            bench.click(pos, &mut |ui| step(ui, &mut state, &mut last));
        }
        assert!(!state.open, "empty menu with no actions must stay closed");
    }

    /// Regression for `L5-05`: when the preset naming entry has its context menu open, a single
    /// `Escape` keystroke must close ONLY the context menu, leaving naming open until a second
    /// `Escape` cancels naming.
    #[test]
    fn escape_dismisses_entry_context_menu_before_preset_naming() {
        use morf::prelude::{Button, KeyPress, PointerInput};

        let t = Tokens::studio();
        let items = sample_items();
        let mut state = PresetBarState::new();
        state.naming = Some((PresetNaming::New, "Warm Pad".into()));
        let mut bench = Bench::new((480.0, 220.0));
        let run = |bench: &mut Bench, input: Input, st: &mut PresetBarState| {
            bench.frame(input, &mut |ui| {
                preset_bar(ui, &t, st, make_spec(&items, 0)).0
            });
        };

        // Frame 1: mount naming entry and record its rect.
        let input_id = Id::of("pb").join("input");
        run(&mut bench, Input::default(), &mut state);
        let entry_pos = centre(bench.rect(input_id.as_str()));

        // Right-click the naming entry to open its context menu.
        run(
            &mut bench,
            Input {
                pointer: PointerInput {
                    pos: Some(entry_pos),
                    down: Button::Secondary.into(),
                    pressed: Button::Secondary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
            &mut state,
        );
        run(
            &mut bench,
            Input {
                pointer: PointerInput {
                    pos: Some(entry_pos),
                    released: Button::Secondary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
            &mut state,
        );
        assert!(state.naming.is_some());

        // 1st Escape: closes entry's context menu ONLY; naming stays open!
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Escape,
                    mods: Default::default(),
                }],
                ..Input::default()
            },
            &mut state,
        );
        assert!(
            state.naming.is_some(),
            "first Escape must dismiss entry context menu only, not cancel preset naming"
        );

        // 2nd Escape: now cancels preset naming cleanly.
        run(
            &mut bench,
            Input {
                keys: vec![KeyPress {
                    key: Key::Escape,
                    mods: Default::default(),
                }],
                ..Input::default()
            },
            &mut state,
        );
        assert!(
            state.naming.is_none(),
            "second Escape must cancel preset naming"
        );
    }
}
