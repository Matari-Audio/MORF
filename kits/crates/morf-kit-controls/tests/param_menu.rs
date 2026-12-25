//! Tests for `param_menu`: right-click / `Shift+F10` triggers, shared Copy/Paste clipboard
//! round-trips, MIDI Learn state transitions, modulation route actions, toggle rows, and custom
//! items.

use morf::geometry::Point;
use morf::prelude::{Button, El, Input, Key, KeyPress, Mods, PointerInput, Ui, Vec2, block, col};
use morf_kit::Tokens;
use morf_kit::testing::{Bench, Host};
use morf_kit_controls::{
    MidiLearnMenuState, ParamMenuAction, ParamMenuCaps, ParamModRoute, clear_param_clipboard,
    copied_param, copy_param, param_menu, param_menu_custom, param_menu_trigger,
};

fn page(el: El) -> El {
    col([el]).pad(16.0).w(420.0).h(340.0)
}

#[test]
fn trigger_fires_on_secondary_click_and_shift_f10() {
    let mut triggered: Vec<Point> = Vec::new();
    let mut build = |ui: &mut Ui| {
        if let Some(p) = param_menu_trigger(ui, "cutoff") {
            triggered.push(p);
        }
        page(
            block(120.0, 28.0)
                .control(morf::prelude::A11y::new("Cutoff", "slider"))
                .id("cutoff"),
        )
    };
    let mut h = Host::new(&mut build);
    let rect = h.bench.rect("cutoff");
    let click_at = Vec2::new(rect.x + 30.0, rect.y + 10.0);

    // Secondary click triggers at pointer position.
    h.button(Button::Secondary, true, click_at, &mut build);
    h.button(Button::Secondary, false, click_at, &mut build);
    // Focus via Tab then Shift+F10 triggers at control center.
    h.key(Key::Tab, "", &mut build);
    h.bench.frame(
        Input {
            keys: vec![KeyPress {
                key: Key::F(10),
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        },
        &mut build,
    );
    drop(build);

    assert_eq!(triggered.len(), 2, "expected 2 triggers: {triggered:?}");
    assert!(
        (triggered[0].x - click_at.x).abs() < 1.0 && (triggered[0].y - click_at.y).abs() < 1.0,
        "secondary click must anchor at pointer ({click_at:?}), got {:?}",
        triggered[0]
    );
    let cx = rect.x + rect.w * 0.5;
    let cy = rect.y + rect.h * 0.5;
    assert!(
        (triggered[1].x - cx).abs() < 1.0 && (triggered[1].y - cy).abs() < 1.0,
        "Shift+F10 must anchor at control center ({cx}, {cy}), got {:?}",
        triggered[1]
    );
}

#[test]
fn copy_paste_round_trips_across_controls_via_shared_clipboard() {
    let t = Tokens::studio();
    let mut open_a = true;
    let mut open_b = false;
    let mut actions: Vec<ParamMenuAction<()>> = Vec::new();

    // Row indices with header("Cutoff"), reset, exact_entry, sep, copy, paste:
    // 0: heading("Cutoff"), 1: Reset, 2: Enter Value..., 3: separator, 4: Copy Value, 5: Paste Value
    let mut build = |ui: &mut Ui| {
        let (ma, pa) = param_menu(
            ui,
            &t,
            "ctx_a",
            &mut open_a,
            Point::new(40.0, 40.0),
            ParamMenuCaps::new()
                .header("Cutoff")
                .current(0.73, "1.8 kHz"),
        );
        let (mb, pb) = param_menu(
            ui,
            &t,
            "ctx_b",
            &mut open_b,
            Point::new(40.0, 40.0),
            ParamMenuCaps::new().header("Resonance"),
        );
        actions.extend(pa);
        actions.extend(pb);
        page(col([
            block(80.0, 24.0).id("a"),
            block(80.0, 24.0).id("b"),
            ma,
            mb,
        ]))
    };
    let mut h = Host::new(&mut build);

    // Initially clipboard is empty, so Paste (row 5) is disabled and clicking it does nothing.
    assert!(copied_param(&mut h.bench.ui).is_none());
    let paste_pos = h.centre("ctx_a:5");
    h.click(paste_pos, &mut build);
    assert!(
        h.bench.ui.rect("ctx_a:menu").is_some(),
        "disabled Paste must keep menu open"
    );

    // Pick Copy Value (row 4) on control A -> populates shared clipboard automatically.
    let copy_pos = h.centre("ctx_a:4");
    h.click(copy_pos, &mut build);
    h.go(copy_pos, &mut build);
    assert_eq!(copied_param(&mut h.bench.ui), Some((0.73, "1.8 kHz")));

    // Open menu on control B and pick Paste (row 5).
    drop(build);
    assert_eq!(actions, vec![ParamMenuAction::Copy]);
    assert!(!open_a);

    open_b = true;
    let mut actions_b: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build_b = |ui: &mut Ui| {
        let (mb, pb) = param_menu(
            ui,
            &t,
            "ctx_b",
            &mut open_b,
            Point::new(40.0, 40.0),
            ParamMenuCaps::new().header("Resonance"),
        );
        actions_b.extend(pb);
        page(col([block(80.0, 24.0).id("b"), mb]))
    };
    h.go(Vec2::new(10.0, 10.0), &mut build_b);
    let paste_b = h.centre("ctx_b:5");
    h.click(paste_b, &mut build_b);
    h.go(paste_b, &mut build_b);
    drop(build_b);

    assert_eq!(actions_b, vec![ParamMenuAction::Paste(0.73)]);
    assert!(!open_b);

    // Manual copy/clear helpers clamp and reset cleanly.
    copy_param(&mut h.bench.ui, 2.5, "100%");
    assert_eq!(copied_param(&mut h.bench.ui), Some((1.0, "100%")));
    clear_param_clipboard(&mut h.bench.ui);
    assert_eq!(copied_param(&mut h.bench.ui), None);
}

#[test]
fn midi_learn_states_emit_arm_cancel_and_unlearn_actions() {
    let t = Tokens::studio();
    let cases = [
        (
            MidiLearnMenuState::Unmapped,
            0usize,
            ParamMenuAction::<()>::MidiLearnArm,
        ),
        (
            MidiLearnMenuState::Armed,
            0usize,
            ParamMenuAction::<()>::MidiLearnCancel,
        ),
        (
            MidiLearnMenuState::Mapped("CC 74".to_owned()),
            1usize,
            ParamMenuAction::<()>::MidiUnlearn,
        ),
    ];

    for (idx, (state, row_index, expected)) in cases.into_iter().enumerate() {
        let mut open = true;
        let mut got = Vec::new();
        let menu_id = format!("midi_{idx}");
        let mut build = |ui: &mut Ui| {
            let (m, pick) = param_menu(
                ui,
                &t,
                menu_id.as_str(),
                &mut open,
                Point::new(30.0, 30.0),
                ParamMenuCaps::new()
                    .reset(false)
                    .exact_entry(false)
                    .copy_paste(false)
                    .midi_learn(state.clone()),
            );
            got.extend(pick);
            page(m)
        };
        let mut h = Host::new(&mut build);
        let row_id = format!("{menu_id}:{row_index}");
        let pos = h.centre(&row_id);
        h.click(pos, &mut build);
        h.go(pos, &mut build);
        drop(build);
        assert_eq!(got, vec![expected], "case {idx}");
        assert!(!open);
    }
}

#[test]
fn mod_routes_support_inspect_clear_and_clear_all() {
    let t = Tokens::studio();
    let routes = [
        ParamModRoute::new(11, "LFO 1 (+30%)"),
        ParamModRoute::new(22, "Env 2 (-15%)"),
    ];

    // 1. Clear All Modulation (row 2 when reset/exact/copy_paste are off: row 0 = LFO 1 submenu,
    //    row 1 = Env 2 submenu, row 2 = Clear All Modulation).
    let mut open = true;
    let mut got: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (m, pick) = param_menu(
            ui,
            &t,
            "modm",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new()
                .reset(false)
                .exact_entry(false)
                .copy_paste(false)
                .mod_routes(&routes),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    let clear_all = h.centre("modm:2");
    h.click(clear_all, &mut build);
    h.go(clear_all, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::ModClearAll]);

    // 2. Open submenu for route 11 (row 0) and pick Clear Route (sub-row 1).
    let mut open = true;
    let mut got: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (m, pick) = param_menu(
            ui,
            &t,
            "modsub",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new()
                .reset(false)
                .exact_entry(false)
                .copy_paste(false)
                .mod_routes(&routes),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    let sub_row = h.centre("modsub:0");
    h.click(sub_row, &mut build);
    let clear_r0 = h.centre("modsub:0:1");
    h.click(clear_r0, &mut build);
    h.go(clear_r0, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::ModClear(11)]);

    // 3. Open submenu for route 22 (row 1) and pick Inspect Route (sub-row 0).
    let mut open = true;
    let mut got: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (m, pick) = param_menu(
            ui,
            &t,
            "modins",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new()
                .reset(false)
                .exact_entry(false)
                .copy_paste(false)
                .mod_routes(&routes),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    let sub_row = h.centre("modins:1");
    h.click(sub_row, &mut build);
    let inspect_r1 = h.centre("modins:1:0");
    h.click(inspect_r1, &mut build);
    h.go(inspect_r1, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::ModInspect(22)]);
}

#[test]
fn toggles_and_custom_items_emit_typed_actions() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Extra {
        Automate,
    }

    let t = Tokens::studio();
    // Rows: 0 Lock, 1 Fine, 2 Snap, 3 sep, 4 Custom(Automate)
    let mut open = true;
    let mut got: Vec<ParamMenuAction<Extra>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (m, pick) = param_menu(
            ui,
            &t,
            "cust",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new()
                .reset(false)
                .exact_entry(false)
                .copy_paste(false)
                .locked(false)
                .fine(true)
                .snap(false)
                .extra([param_menu_custom("Show Automation", Extra::Automate)]),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    let custom_pos = h.centre("cust:4");
    h.click(custom_pos, &mut build);
    h.go(custom_pos, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::Custom(Extra::Automate)]);

    // Closed menu returns empty element and no action.
    let mut bench = Bench::new((200.0, 120.0));
    let mut closed = false;
    bench.frame(
        Input {
            pointer: PointerInput::default(),
            ..Input::default()
        },
        &mut |ui| {
            let (el, pick) = param_menu::<Extra>(
                ui,
                &t,
                "closed",
                &mut closed,
                Point::new(10.0, 10.0),
                ParamMenuCaps::new(),
            );
            assert_eq!(pick, None);
            el
        },
    );
    assert!(bench.ui.rect("closed:menu").is_none());
}

#[test]
fn at_default_and_locked_disable_mutating_actions() {
    let t = Tokens::studio();

    // 1. at_default(true) disables Reset (row 0), while Enter Value (row 1) remains enabled.
    let mut open = true;
    let mut got: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        let (m, pick) = param_menu(
            ui,
            &t,
            "atdef",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new().at_default(true).copy_paste(false),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    let reset_pos = h.centre("atdef:0");
    h.click(reset_pos, &mut build);
    assert!(
        h.bench.ui.rect("atdef:menu").is_some(),
        "disabled Reset at default must keep menu open"
    );
    let enter_pos = h.centre("atdef:1");
    h.click(enter_pos, &mut build);
    h.go(enter_pos, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::EnterExact]);

    // 2. locked(true) disables Reset (0), Enter Value (1), and Paste (4) even with clipboard
    //    populated, while Copy (3) remains enabled.
    let mut open = true;
    let mut got: Vec<ParamMenuAction<()>> = Vec::new();
    let mut build = |ui: &mut Ui| {
        copy_param(ui, 0.5, "50%");
        let (m, pick) = param_menu(
            ui,
            &t,
            "lck",
            &mut open,
            Point::new(30.0, 30.0),
            ParamMenuCaps::new().locked(true),
        );
        got.extend(pick);
        page(m)
    };
    let mut h = Host::new(&mut build);
    // Rows: 0 Reset (disabled), 1 Enter (disabled), 2 sep, 3 Copy (enabled), 4 Paste (disabled)
    for disabled_row in ["lck:0", "lck:1", "lck:4"] {
        let p = h.centre(disabled_row);
        h.click(p, &mut build);
        assert!(
            h.bench.ui.rect("lck:menu").is_some(),
            "locked row {disabled_row} must be disabled"
        );
    }
    let copy_pos = h.centre("lck:3");
    h.click(copy_pos, &mut build);
    h.go(copy_pos, &mut build);
    drop(build);
    assert_eq!(got, vec![ParamMenuAction::Copy]);
}
